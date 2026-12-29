package simee

import (
	"archive/tar"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"regexp"
	"runtime"
	"strings"
	"syscall"
	"time"
)

// Version is the simee release this client was made for, the one Install installs unless
// Options.Version names another. A test keeps it equal to the workspace's version.
const Version = "0.6.0"

const (
	releases = "https://github.com/auto-mobile-oss/simee/releases/download/v"
	// How long `simee --version` may take: macOS checks a new executable the first time it runs.
	versionTimeout = 30 * time.Second
	// A download that brings nothing for this long has failed.
	stalledAfter = 60 * time.Second
	// Far above any release, so that a hostile archive can't fill the disk.
	maxArchive  = 1 << 30
	maxUnpacked = 4 << 30
	maxEntries  = 10_000
)

// Targets are the hosts with a release archive Install can use, by GOOS/GOARCH.
var targets = map[string]string{
	"darwin/arm64": "aarch64-apple-darwin",
	"darwin/amd64": "x86_64-apple-darwin",
	"linux/arm64":  "aarch64-unknown-linux-gnu",
	"linux/amd64":  "x86_64-unknown-linux-gnu",
}

// Found is a simee that runs.
type Found struct {
	Path, Version string
	// By is the rule that found it: `executable` (the path the caller named), `install_dir`,
	// `SIMEE_INSTALL_DIR`, `PATH` or `default` (~/.simee/bin).
	By string
}

// Find looks for a simee that runs, and downloads nothing. The first of these that has one wins:
// options.Executable, options.InstallDir, $SIMEE_INSTALL_DIR, PATH, ~/.simee/bin. One the caller
// named that doesn't run is a NotInstalledError, not a reason to look further. With options.Version
// set, one of another version is an OtherVersionInstalledError.
func Find(ctx context.Context, options Options) (Found, error) {
	found, err := find(ctx, options)
	if wanted := strings.TrimPrefix(options.Version, "v"); err == nil && wanted != "" && found.Version != wanted {
		return Found{}, &OtherVersionInstalledError{Dir: filepath.Dir(found.Path), Version: found.Version, Wanted: wanted}
	}
	return found, err
}

func find(ctx context.Context, options Options) (Found, error) {
	if options.Executable != "" {
		file, err := exec.LookPath(options.Executable)
		if err != nil {
			return Found{}, &NotInstalledError{Path: options.Executable, Err: err}
		}
		return run(ctx, file, "executable")
	}
	if options.InstallDir != "" {
		if file := filepath.Join(options.InstallDir, "simee"); exists(file) {
			return run(ctx, file, "install_dir")
		}
	}
	onPath, err := exec.LookPath("simee")
	if err != nil {
		onPath = ""
	}
	for _, at := range []struct{ file, by string }{
		{inDir(os.Getenv("SIMEE_INSTALL_DIR")), "SIMEE_INSTALL_DIR"},
		{onPath, "PATH"},
		{inDir(defaultInstallDir()), "default"},
	} {
		if at.file == "" || !exists(at.file) {
			continue
		}
		if found, err := run(ctx, at.file, at.by); err == nil || ctx.Err() != nil {
			return found, err
		}
	}
	return Found{}, &NotInstalledError{}
}

// Install puts options.Version (Version when empty) of simee in options.InstallDir, else
// $SIMEE_INSTALL_DIR, else ~/.simee/bin, and returns it. When that version is there already it does
// nothing; another version there is an OtherVersionInstalledError unless options.Replace.
//
// The release's archive and its .sha256 come from options.DownloadDir (else $SIMEE_DOWNLOAD_DIR),
// from its directory `simee`, or are downloaded and kept there. Without a download directory they
// are downloaded into a temporary one in the install directory. Nothing is unpacked before the
// checksum matches, and nothing is put in place before the new simee ran. Of several processes that
// install at once, one does and the others wait for it.
//
// Its other failures (an archive that isn't safe to unpack, a directory that can't be written) are
// an InstallError. It adds nothing to PATH and doesn't run `simee setup`. macOS and Linux only.
func Install(ctx context.Context, options Options) (Found, error) {
	found, err := install(ctx, options)
	switch err.(type) {
	case nil, *UnsupportedHostError, *ChecksumMismatchError, *DownloadFailedError, *OtherVersionInstalledError:
		return found, err
	}
	if ctx.Err() != nil {
		return Found{}, ctx.Err()
	}
	return Found{}, &InstallError{err}
}

func install(ctx context.Context, options Options) (Found, error) {
	if options.Executable != "" {
		return Found{}, errors.New("Options.Executable names a simee, so there is nothing to install: use InstallDir")
	}
	target, err := hostTarget(ctx)
	if err != nil {
		return Found{}, err
	}
	version := strings.TrimPrefix(options.Version, "v")
	if version == "" {
		version = Version
	}
	if !versionText.MatchString(version) {
		return Found{}, fmt.Errorf("%q is not a simee version, like %s", options.Version, Version)
	}
	dir, by := options.InstallDir, "install_dir"
	if dir == "" {
		dir, by = os.Getenv("SIMEE_INSTALL_DIR"), "SIMEE_INSTALL_DIR"
	}
	if dir == "" {
		dir, by = defaultInstallDir(), "default"
	}
	if dir == "" {
		return Found{}, errors.New("no home directory: name one to install simee in (Options.InstallDir)")
	}
	if dir, err = filepath.Abs(dir); err != nil {
		return Found{}, err
	}
	if found, err := installed(ctx, dir, by, version, options.Replace); found.Path != "" || err != nil {
		return found, err
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return Found{}, err
	}
	unlock, err := lock(ctx, filepath.Join(dir, ".install.lock"))
	if err != nil {
		return Found{}, err
	}
	defer unlock()
	// Another process may have installed it while this one waited.
	if found, err := installed(ctx, dir, by, version, options.Replace); found.Path != "" || err != nil {
		return found, err
	}

	// What an install that was killed left: this one has the lock, so none is in use.
	left, _ := filepath.Glob(filepath.Join(globText.Replace(dir), ".install-*"))
	for _, old := range left {
		os.RemoveAll(old)
	}
	// In the install directory, so that putting a file in place is a rename.
	tmp, err := os.MkdirTemp(dir, ".install-")
	if err != nil {
		return Found{}, err
	}
	defer os.RemoveAll(tmp)
	name := "simee-v" + version + "-" + target
	from := options.ReleaseURL
	if from == "" {
		from = releases + version
	}
	keep := options.DownloadDir
	if keep == "" {
		keep = os.Getenv("SIMEE_DOWNLOAD_DIR")
	}
	if keep == "" {
		keep = tmp
	}
	archive, err := fetch(ctx, from, filepath.Join(keep, "simee"), name+".tar.gz")
	if err != nil {
		return Found{}, err
	}
	defer archive.Close()
	unpacked := filepath.Join(tmp, "new")
	if err := unpack(ctx, archive, unpacked, name, maxUnpacked); err != nil {
		return Found{}, fmt.Errorf("%s.tar.gz: %w", name, err)
	}
	if info, err := os.Lstat(filepath.Join(unpacked, "simee")); err != nil || !info.Mode().IsRegular() {
		return Found{}, fmt.Errorf("%s.tar.gz has no simee in it", name)
	}
	if says, err := versionOf(ctx, filepath.Join(unpacked, "simee")); err != nil {
		return Found{}, fmt.Errorf("the simee in %s.tar.gz doesn't run here: %w", name, err)
	} else if says != version {
		return Found{}, fmt.Errorf("the simee in %s.tar.gz is %s", name, says)
	}
	if err := place(unpacked, dir, tmp); err != nil {
		return Found{}, err
	}
	return Found{Path: filepath.Join(dir, "simee"), Version: version, By: by}, nil
}

// globText makes a path match only itself.
var globText = strings.NewReplacer(`\`, `\\`, "*", `\*`, "?", `\?`, "[", `\[`)

var versionText = regexp.MustCompile(`^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?$`)

// executable is the simee that starts a server for these options: found, or installed when the
// caller asked for that.
func executable(ctx context.Context, options Options) (Found, error) {
	if options.Start != "simee" {
		options.Executable = options.Start
	}
	if options.Install && options.InstallDir != "" {
		return Install(ctx, options)
	}
	found, err := Find(ctx, options)
	if missing := (*NotInstalledError)(nil); options.Install && errors.As(err, &missing) {
		return Install(ctx, options)
	}
	return found, err
}

// installed is the simee in dir, a zero Found when there is none or it may be replaced.
func installed(ctx context.Context, dir, by, version string, replace bool) (Found, error) {
	file := filepath.Join(dir, "simee")
	if !exists(file) {
		return Found{}, nil
	}
	says, err := versionOf(ctx, file)
	switch {
	case ctx.Err() != nil:
		return Found{}, ctx.Err()
	case err == nil && says == version:
		return Found{Path: file, Version: version, By: by}, nil
	case replace:
		return Found{}, nil
	}
	return Found{}, &OtherVersionInstalledError{Dir: dir, Version: says, Wanted: version, Err: err}
}

func inDir(dir string) string {
	if dir == "" {
		return ""
	}
	return filepath.Join(dir, "simee")
}

func defaultInstallDir() string {
	home, err := os.UserHomeDir()
	if err != nil {
		return ""
	}
	return filepath.Join(home, ".simee", "bin")
}

// exists says whether anything is at file, a broken link included.
func exists(file string) bool {
	_, err := os.Lstat(file)
	return !errors.Is(err, fs.ErrNotExist)
}

func run(ctx context.Context, file, by string) (Found, error) {
	file, err := filepath.Abs(file)
	if err != nil {
		return Found{}, err
	}
	version, err := versionOf(ctx, file)
	if ctx.Err() != nil {
		return Found{}, ctx.Err()
	}
	if err != nil {
		return Found{}, &NotInstalledError{Path: file, Err: err}
	}
	return Found{Path: file, Version: version, By: by}, nil
}

// versionOf runs `simee [args] --version`, which prints `simee 0.5.1`.
func versionOf(ctx context.Context, file string, args ...string) (string, error) {
	ctx, cancel := context.WithTimeout(ctx, versionTimeout)
	defer cancel()
	for try := 0; ; try++ {
		cmd := exec.CommandContext(ctx, file, append(args, "--version")...)
		cmd.WaitDelay = time.Second
		out, err := cmd.Output()
		// A process this program is starting right now may still hold the new file open for writing.
		if errors.Is(err, syscall.ETXTBSY) && try < 50 {
			time.Sleep(20 * time.Millisecond)
			continue
		}
		if failed := (*exec.ExitError)(nil); errors.As(err, &failed) {
			return "", fmt.Errorf("`simee --version`: %w: %s", err, strings.TrimSpace(string(failed.Stderr)))
		}
		if err != nil {
			return "", err
		}
		words := strings.Fields(string(out))
		if len(words) != 2 || words[0] != "simee" {
			return "", fmt.Errorf("`simee --version` said %.80q", out)
		}
		return words[1], nil
	}
}

// host is this process's GOOS and GOARCH; a test names another.
var host = func() (goos, goarch string) { return runtime.GOOS, runtime.GOARCH }

// hostTarget is the release target for this host, chosen as scripts/release/install.sh does.
func hostTarget(ctx context.Context) (string, error) {
	goos, goarch := host()
	name := goos + "/" + goarch
	switch name {
	case "darwin/amd64":
		// An x86_64 program under Rosetta on Apple silicon: the arm64 build.
		out, _ := exec.CommandContext(ctx, "/usr/sbin/sysctl", "-n", "sysctl.proc_translated").Output()
		if strings.TrimSpace(string(out)) == "1" {
			name = "darwin/arm64"
		}
	case "linux/amd64", "linux/arm64":
		loader := map[string]string{"amd64": "/lib64/ld-linux-x86-64.so.2", "arm64": "/lib/ld-linux-aarch64.so.1"}[goarch]
		if !exists(loader) {
			name += " without glibc"
		}
	}
	if target := targets[name]; target != "" {
		return target, nil
	}
	return "", &UnsupportedHostError{Host: name}
}

// fetch is the checked archive `file`, open at its start: dir's when it has it and its .sha256,
// else downloaded and kept there.
func fetch(ctx context.Context, from, dir, file string) (_ *os.File, err error) {
	kept := filepath.Join(dir, file)
	if exists(kept) && exists(kept+".sha256") {
		return checked(kept, kept+".sha256", kept)
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	// Another install may use the same directory: each downloads under names of its own.
	part, err := os.MkdirTemp(dir, ".part.")
	if err != nil {
		return nil, err
	}
	defer os.RemoveAll(part)
	base := strings.TrimSuffix(from, "/") + "/" + file
	archive, sum := filepath.Join(part, file), filepath.Join(part, file+".sha256")
	if err := download(ctx, base+".sha256", sum, 4096); err != nil {
		return nil, err
	}
	if err := download(ctx, base, archive, maxArchive); err != nil {
		return nil, err
	}
	open, err := checked(archive, sum, base)
	if err != nil {
		return nil, err
	}
	// The .sha256 last: with both there, the archive is whole.
	if err := errors.Join(os.Rename(archive, kept), os.Rename(sum, kept+".sha256")); err != nil {
		open.Close()
		return nil, err
	}
	return open, nil
}

// checked opens archive and compares its SHA-256 with the one in sum; shown names it in an error.
func checked(archive, sum, shown string) (*os.File, error) {
	text, err := os.ReadFile(sum)
	if err != nil {
		return nil, err
	}
	want, _, _ := strings.Cut(strings.TrimSpace(string(text)), " ")
	want = strings.ToLower(want)
	if raw, err := hex.DecodeString(want); err != nil || len(raw) != sha256.Size {
		want = ""
	}
	open, err := os.Open(archive)
	if err != nil {
		return nil, err
	}
	hash := sha256.New()
	_, err = io.Copy(hash, open)
	if err == nil {
		_, err = open.Seek(0, io.SeekStart)
	}
	if got := hex.EncodeToString(hash.Sum(nil)); err == nil && got != want {
		err = &ChecksumMismatchError{File: shown, Want: want, Got: got}
	}
	if err != nil {
		open.Close()
		return nil, err
	}
	return open, nil
}

// errRefused is a URL a download may not use.
var errRefused = errors.New("refused: only https, or http to this host's own loopback address")

func allowed(to *url.URL) error {
	name := to.Hostname()
	ip := net.ParseIP(name)
	if to.Scheme == "https" || to.Scheme == "http" && (name == "localhost" || ip != nil && ip.IsLoopback()) {
		return nil
	}
	return errRefused
}

var downloads = &http.Client{CheckRedirect: func(to *http.Request, via []*http.Request) error {
	if len(via) >= 10 {
		return errors.New("stopped after 10 redirects")
	}
	if via[len(via)-1].URL.Scheme == "https" && to.URL.Scheme != "https" {
		return errRefused
	}
	return allowed(to.URL)
}}

// download saves what is at from as file, which must not exist, and refuses more than limit bytes.
func download(ctx context.Context, from, file string, limit int64) error {
	parent := ctx
	ctx, cancel := context.WithCancelCause(ctx)
	defer cancel(nil)
	stalled := time.AfterFunc(stalledAfter, func() { cancel(fmt.Errorf("nothing came for %v", stalledAfter)) })
	defer stalled.Stop()
	shown := from
	failed := func(retryable bool, err error) error {
		if parent.Err() != nil {
			return parent.Err()
		}
		if cause := context.Cause(ctx); cause != nil {
			err = cause
		}
		return &DownloadFailedError{URL: shown, Retryable: retryable && !errors.Is(err, errRefused), Err: err}
	}
	to, err := url.Parse(from)
	if err != nil {
		return err
	}
	shown = to.Redacted()
	if err := allowed(to); err != nil {
		return failed(false, err)
	}
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, from, nil)
	if err != nil {
		return err
	}
	// The file as it is: Go would unpack a .tar.gz that a server labels as gzip encoding.
	request.Header.Set("Accept-Encoding", "identity")
	reply, err := downloads.Do(request)
	if err != nil {
		return failed(true, err)
	}
	defer reply.Body.Close()
	if code := reply.StatusCode; code != http.StatusOK {
		again := code >= 500 || code == http.StatusRequestTimeout || code == http.StatusTooManyRequests
		return failed(again, errors.New(reply.Status))
	}
	out, err := os.OpenFile(file, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o644)
	if err != nil {
		return err
	}
	body := readFunc(func(p []byte) (int, error) {
		n, err := reply.Body.Read(p)
		stalled.Reset(stalledAfter)
		if err != nil && err != io.EOF {
			err = failed(true, err)
		}
		return n, err
	})
	size, err := io.Copy(out, io.LimitReader(body, limit+1))
	if err := errors.Join(err, out.Close()); err != nil {
		return err
	}
	if size > limit {
		return failed(false, fmt.Errorf("more than %d bytes", limit))
	}
	return nil
}

type readFunc func([]byte) (int, error)

func (f readFunc) Read(p []byte) (int, error) { return f(p) }

// unpack writes the archive's directory `top` as dir, a new directory. Everything in the archive
// must be under top. A symlink is refused wherever it leads, so nothing is written through one; a
// hard link may name only a file unpacked before it.
func unpack(ctx context.Context, archive io.Reader, dir, top string, limit int64) error {
	unzipped, err := gzip.NewReader(archive)
	if err != nil {
		return err
	}
	if err := os.Mkdir(dir, 0o755); err != nil {
		return err
	}
	entries := tar.NewReader(unzipped)
	for count := 0; ; count++ {
		entry, err := entries.Next()
		if err == io.EOF {
			return nil
		}
		if err == nil {
			err = ctx.Err()
		}
		if err != nil {
			return err
		}
		if count >= maxEntries {
			return fmt.Errorf("more than %d entries", maxEntries)
		}
		// macOS's tar keeps extended attributes in `._` files.
		if entry.Typeflag == tar.TypeXGlobalHeader || strings.HasPrefix(path.Base(entry.Name), "._") {
			continue
		}
		to, err := under(dir, top, entry.Name)
		if err != nil {
			return err
		}
		if entry.Typeflag == tar.TypeDir {
			if err := os.MkdirAll(to, 0o755); err != nil {
				return err
			}
			continue
		}
		if to == dir {
			return fmt.Errorf("%q is not a directory", entry.Name)
		}
		if err := os.MkdirAll(filepath.Dir(to), 0o755); err != nil {
			return err
		}
		switch entry.Typeflag {
		case tar.TypeReg:
			if limit -= entry.Size; limit < 0 {
				return errors.New("it unpacks to too many bytes")
			}
			out, err := os.OpenFile(to, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o644|fs.FileMode(entry.Mode)&0o111)
			if err != nil {
				return err
			}
			_, err = io.Copy(out, entries)
			if err := errors.Join(err, out.Close()); err != nil {
				return err
			}
		case tar.TypeLink:
			first, err := under(dir, top, entry.Linkname)
			if err != nil {
				return err
			}
			if err := os.Link(first, to); err != nil {
				return err
			}
		default:
			return fmt.Errorf("%q is neither a file, a directory nor a hard link", entry.Name)
		}
	}
}

// under is where the archive's entry `name` goes, refused when it isn't in the directory top.
func under(dir, top, name string) (string, error) {
	first, rest, _ := strings.Cut(strings.TrimPrefix(name, "./"), "/")
	if first == top && (strings.Trim(rest, "/") == "" || filepath.IsLocal(rest)) {
		return filepath.Join(dir, rest), nil
	}
	return "", fmt.Errorf("%q is outside %s/", name, top)
}

// place moves what was unpacked into dir, `simee` last: until then the install isn't there. What a
// running simee has open stays as it was, since each file is replaced, never written.
func place(unpacked, dir, tmp string) error {
	entries, err := os.ReadDir(unpacked)
	if err != nil {
		return err
	}
	var names []string
	for _, entry := range entries {
		switch name := entry.Name(); name {
		case "simee", "LICENSE", "README.md", "CHANGELOG.md":
		default:
			names = append(names, name)
		}
	}
	old, err := os.MkdirTemp(tmp, "old.")
	if err != nil {
		return err
	}
	for _, name := range append(names, "simee") {
		from, to := filepath.Join(unpacked, name), filepath.Join(dir, name)
		// A rename replaces a file but not a directory: an old one is moved away first.
		if was, err := os.Lstat(to); err == nil {
			if now, err := os.Lstat(from); err != nil {
				return err
			} else if was.IsDir() || now.IsDir() {
				if err := os.Rename(to, filepath.Join(old, name)); err != nil {
					return err
				}
			}
		}
		if err := os.Rename(from, to); err != nil {
			return err
		}
	}
	return nil
}
