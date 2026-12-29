//go:build darwin || linux

package simee

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"
)

// fakeSimee is a `simee` that says its version, and starts the server of `started` like the real
// one: it notes its arguments and directories in `ran` beside the socket.
func fakeSimee(version string) string {
	return `#!/bin/sh
for last; do :; done
if [ "$last" = --version ]; then echo "simee ` + version + `"; exit; fi
dir=$(dirname "$SIMEE_SOCKET")
{ echo "$*"; env | grep '^SIMEE_.*_\(DIR\|SET\)=' | sort; } >> "$dir/ran"
mv "$SIMEE_SOCKET.later" "$SIMEE_SOCKET"
`
}

// oldSimee is one from before the directory options.
const oldSimee = "#!/bin/sh\n[ \"$1\" = --version ] || { echo \"unexpected argument $1\" >&2; exit 2; }\necho simee 0.5.1\n"

// clean gives the test a home of its own and a PATH and environment without simee.
func clean(t *testing.T) (home string) {
	t.Helper()
	home = t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
	for _, name := range []string{"SIMEE_INSTALL_DIR", "SIMEE_DOWNLOAD_DIR", "SIMEE_STATE_DIR", "SIMEE_SOCKET"} {
		t.Setenv(name, "")
	}
	return home
}

func script(t *testing.T, file, text string) string {
	t.Helper()
	must(t, os.MkdirAll(filepath.Dir(file), 0o755))
	must(t, os.WriteFile(file, []byte(text), 0o755))
	return file
}

// entry is one of an archive: a file, unless kind says otherwise.
type entry struct {
	name, text string
	kind       byte
	link       string
}

func archive(t *testing.T, entries ...entry) []byte {
	t.Helper()
	var out bytes.Buffer
	zipped := gzip.NewWriter(&out)
	files := tar.NewWriter(zipped)
	for _, e := range entries {
		header := &tar.Header{Name: e.name, Typeflag: e.kind, Linkname: e.link, Mode: 0o755, Size: int64(len(e.text))}
		if e.kind == 0 {
			header.Typeflag = tar.TypeReg
		}
		must(t, files.WriteHeader(header))
		_, err := files.Write([]byte(e.text))
		must(t, err)
	}
	must(t, errors.Join(files.Close(), zipped.Close()))
	return out.Bytes()
}

func top(t *testing.T, version string) string {
	t.Helper()
	target, err := hostTarget(t.Context())
	must(t, err)
	return "simee-v" + version + "-" + target
}

// good is a release's archive, laid out as release.yml packs it.
func good(t *testing.T, version string) []byte {
	name := top(t, version)
	return archive(t,
		entry{name: name + "/", kind: tar.TypeDir},
		entry{name: name + "/LICENSE", text: "MIT"},
		entry{name: name + "/._simee", text: "attributes"},
		entry{name: name + "/simee", text: fakeSimee(version)},
		entry{name: name + "/emu", text: "emu " + version},
		entry{name: name + "/emulator/", kind: tar.TypeDir},
		entry{name: name + "/emulator/emu", kind: tar.TypeLink, link: name + "/emu"},
	)
}

func sumOf(data []byte, name string) string {
	return fmt.Sprintf("%x  %s\n", sha256.Sum256(data), name)
}

// release is a file server with a release on it, and the paths it was asked for.
type release struct {
	*httptest.Server
	lock  sync.Mutex
	files map[string]http.HandlerFunc
	asked []string
}

func content(data []byte) http.HandlerFunc {
	return func(w http.ResponseWriter, _ *http.Request) { w.Write(data) }
}

func publish(t *testing.T, version string, data []byte) *release {
	t.Helper()
	file := top(t, version) + ".tar.gz"
	r := &release{files: map[string]http.HandlerFunc{
		"/" + file:             content(data),
		"/" + file + ".sha256": content([]byte(sumOf(data, file))),
	}}
	r.Server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, q *http.Request) {
		r.lock.Lock()
		r.asked = append(r.asked, q.URL.Path)
		answer := r.files[q.URL.Path]
		r.lock.Unlock()
		if answer == nil {
			http.NotFound(w, q)
			return
		}
		answer(w, q)
	}))
	t.Cleanup(r.Close)
	return r
}

// set answers a path another way from now on.
func (r *release) set(path string, answer http.HandlerFunc) {
	r.lock.Lock()
	defer r.lock.Unlock()
	r.files[path] = answer
}

func (r *release) requests() []string {
	r.lock.Lock()
	defer r.lock.Unlock()
	return slices.Clone(r.asked)
}

// tree is every path under dir but the lock file.
func tree(t *testing.T, dir string) (paths []string) {
	t.Helper()
	must(t, filepath.WalkDir(dir, func(at string, _ fs.DirEntry, err error) error {
		if name, _ := filepath.Rel(dir, at); err == nil && name != "." && name != ".install.lock" {
			paths = append(paths, name)
		}
		return err
	}))
	return paths
}

// as is err as a T, or the end of the test.
func as[T error](t *testing.T, err error) (typed T) {
	t.Helper()
	if !errors.As(err, &typed) {
		t.Fatalf("got %T: %v", err, err)
	}
	return typed
}

func TestTheVersionIsTheWorkspaces(t *testing.T) {
	text, err := os.ReadFile("../../Cargo.toml")
	must(t, err)
	found := regexp.MustCompile(`(?m)^version = "(.*)"$`).FindSubmatch(text)
	check(t, "simee.Version", Version, string(found[1]))
}

func TestFindTakesTheFirstPlaceThatHasASimee(t *testing.T) {
	home := clean(t)
	_, err := Find(t.Context(), Options{})
	if missing := as[*NotInstalledError](t, err); missing.Path != "" || !strings.Contains(err.Error(), "Options.Install") {
		t.Errorf("got %v", err)
	}
	// From the last place to the first, each wins over the ones before.
	dir := t.TempDir()
	var options Options
	for i, place := range []struct {
		by, file string
		set      func()
	}{
		{"default", home + "/.simee/bin/simee", func() {}},
		{"PATH", dir + "/path/simee", func() { t.Setenv("PATH", dir+"/path:"+os.Getenv("PATH")) }},
		{"SIMEE_INSTALL_DIR", dir + "/env/simee", func() { t.Setenv("SIMEE_INSTALL_DIR", dir+"/env") }},
		{"install_dir", dir + "/named/simee", func() { options.InstallDir = dir + "/named" }},
		{"executable", dir + "/exe/other-name", func() { options.Executable = dir + "/exe/other-name" }},
	} {
		version := fmt.Sprintf("1.0.%d", i)
		script(t, place.file, fakeSimee(version))
		place.set()
		found, err := Find(t.Context(), options)
		must(t, err)
		check(t, place.by, found, Found{Path: place.file, Version: version, By: place.by})
	}
	options.Version = "2.0.0"
	_, err = Find(t.Context(), options)
	check(t, "another version than the one named", *as[*OtherVersionInstalledError](t, err),
		OtherVersionInstalledError{Dir: dir + "/exe", Version: "1.0.4", Wanted: "2.0.0"})
}

func TestABrokenSimeeIsAnErrorWhereTheCallerNamedItAndPassedOverElsewhere(t *testing.T) {
	clean(t)
	dir := t.TempDir()
	broken := script(t, dir+"/broken/simee", "#!/bin/sh\necho no such library >&2\nexit 1\n")
	works := script(t, dir+"/works/simee", fakeSimee("1.0.0"))
	t.Setenv("PATH", dir+"/works:"+os.Getenv("PATH"))
	for _, options := range []Options{{Executable: broken}, {InstallDir: dir + "/broken"}} {
		_, err := Find(t.Context(), options)
		if as[*NotInstalledError](t, err).Path != broken || !strings.Contains(err.Error(), "no such library") {
			t.Errorf("got %v", err)
		}
	}
	_, err := Find(t.Context(), Options{Executable: dir + "/none/simee"})
	check(t, "a path with nothing", as[*NotInstalledError](t, err).Path, dir+"/none/simee")
	t.Setenv("SIMEE_INSTALL_DIR", dir+"/broken")
	found, err := Find(t.Context(), Options{InstallDir: dir + "/empty"})
	must(t, err)
	check(t, "found", found.Path, works)
}

func TestInstallPutsTheReleaseInPlaceOnce(t *testing.T) {
	home := clean(t)
	r := publish(t, "1.2.3", good(t, "1.2.3"))
	dir := filepath.Join(t.TempDir(), "bin")
	options := Options{InstallDir: dir, Version: "v1.2.3", ReleaseURL: r.URL + "/"}
	want := Found{Path: dir + "/simee", Version: "1.2.3", By: "install_dir"}
	for range 2 { // The second finds it there.
		found, err := Install(t.Context(), options)
		must(t, err)
		check(t, "installed", found, want)
	}
	check(t, "downloads", len(r.requests()), 2)
	check(t, "files", tree(t, dir), []string{"emu", "emulator", "emulator/emu", "simee"})
	one, err := os.Stat(dir + "/emu")
	must(t, err)
	two, err := os.Stat(dir + "/emulator/emu")
	must(t, err)
	check(t, "emulator/emu is emu", os.SameFile(one, two), true)
	check(t, "the home directory", tree(t, home), []string(nil))

	// With no directory named: ~/.simee/bin.
	found, err := Install(t.Context(), Options{Version: "1.2.3", ReleaseURL: r.URL})
	must(t, err)
	check(t, "installed", found, Found{Path: home + "/.simee/bin/simee", Version: "1.2.3", By: "default"})
}

func TestADownloadDirectoryIsFilledAndThenNeedsNoNetwork(t *testing.T) {
	clean(t)
	r := publish(t, "1.2.3", good(t, "1.2.3"))
	kept := t.TempDir()
	options := Options{InstallDir: t.TempDir(), DownloadDir: kept, Version: "1.2.3", ReleaseURL: r.URL}
	_, err := Install(t.Context(), options)
	must(t, err)
	file := top(t, "1.2.3") + ".tar.gz"
	check(t, "kept", tree(t, kept), []string{"simee", "simee/" + file, "simee/" + file + ".sha256"})
	r.Close()

	options.InstallDir = t.TempDir()
	_, err = Install(t.Context(), options)
	must(t, err)
	// The variable names one too.
	t.Setenv("SIMEE_DOWNLOAD_DIR", kept)
	_, err = Install(t.Context(), Options{InstallDir: t.TempDir(), Version: "1.2.3", ReleaseURL: r.URL})
	must(t, err)

	// Checked every time; what was there before stays.
	must(t, os.WriteFile(filepath.Join(kept, "simee", file), []byte("altered"), 0o644))
	options.InstallDir = t.TempDir()
	_, err = Install(t.Context(), options)
	as[*ChecksumMismatchError](t, err)
	check(t, "still kept", len(tree(t, kept)), 3)
	check(t, "installed", tree(t, options.InstallDir), []string(nil))
}

func TestAFailedDownloadInstallsAndKeepsNothing(t *testing.T) {
	clean(t)
	data := good(t, "1.2.3")
	file := "/" + top(t, "1.2.3") + ".tar.gz"
	redirect := func(to string) http.HandlerFunc {
		return func(w http.ResponseWriter, q *http.Request) { http.Redirect(w, q, to, http.StatusFound) }
	}
	for _, c := range []struct {
		name      string
		path      string
		answer    http.HandlerFunc
		checksum  bool
		retryable bool
	}{
		{"another checksum", file + ".sha256", content([]byte(sumOf([]byte("x"), "f"))), true, false},
		{"no checksum in the .sha256", file + ".sha256", content([]byte("<html>")), true, false},
		{"cut off", file, func(w http.ResponseWriter, _ *http.Request) {
			w.Header().Set("Content-Length", strconv.Itoa(len(data)))
			w.Write(data[:len(data)/2])
		}, false, true},
		{"no such release", file, http.NotFound, false, false},
		{"a server's failure", file, func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(503) }, false, true},
		{"a redirect to http", file, redirect("http://example.invalid/simee"), false, false},
		{"a redirect to a file", file, redirect("file:///etc/hosts"), false, false},
	} {
		t.Run(c.name, func(t *testing.T) {
			r := publish(t, "1.2.3", data)
			r.set(c.path, c.answer)
			dir, kept := t.TempDir(), t.TempDir()
			_, err := Install(t.Context(), Options{InstallDir: dir, DownloadDir: kept, Version: "1.2.3", ReleaseURL: r.URL})
			if c.checksum {
				as[*ChecksumMismatchError](t, err)
			} else {
				check(t, err.Error(), as[*DownloadFailedError](t, err).Retryable, c.retryable)
			}
			check(t, "installed", tree(t, dir), []string(nil))
			check(t, "kept", tree(t, kept), []string{"simee"})
		})
	}
}

func TestOnlyHTTPSAndLoopbackAreDownloadedFrom(t *testing.T) {
	clean(t)
	for _, from := range []string{"http://example.invalid", "http://127.0.0.1.example.invalid", "file:///tmp", "ftp://localhost"} {
		_, err := Install(t.Context(), Options{InstallDir: t.TempDir(), Version: "1.2.3", ReleaseURL: from})
		if failed := as[*DownloadFailedError](t, err); failed.Retryable || !errors.Is(err, errRefused) {
			t.Errorf("%s: got %v", from, err)
		}
	}
	// From https, not even to a loopback address.
	first, err := http.NewRequest("GET", "https://example.invalid", nil)
	must(t, err)
	next, err := http.NewRequest("GET", "http://127.0.0.1", nil)
	must(t, err)
	check(t, "https to http", downloads.CheckRedirect(next, []*http.Request{first}), errRefused)
}

func TestAnArchiveThatIsNotSafeIsRefused(t *testing.T) {
	clean(t)
	name := top(t, "1.2.3")
	outside := filepath.Join(t.TempDir(), "outside")
	simee := entry{name: name + "/simee", text: fakeSimee("1.2.3")}
	for what, entries := range map[string][]entry{
		"absolute":                  {simee, {name: outside, text: "x"}},
		"absolute under top":        {simee, {name: name + "/" + outside, text: "x"}},
		"parent":                    {simee, {name: name + "/../../outside", text: "x"}},
		"parent in the middle":      {simee, {name: name + "/a/../../../outside", text: "x"}},
		"beside the top":            {simee, {name: "other/file", text: "x"}},
		"symlink out":               {simee, {name: name + "/emulator", kind: tar.TypeSymlink, link: filepath.Dir(outside)}, {name: name + "/emulator/outside", text: "x"}},
		"symlink inside":            {simee, {name: name + "/emu", kind: tar.TypeSymlink, link: "simee"}},
		"hard link out":             {simee, {name: name + "/emu", kind: tar.TypeLink, link: "../../outside"}},
		"hard link to an absolute":  {simee, {name: name + "/emu", kind: tar.TypeLink, link: "/etc/hosts"}},
		"device":                    {simee, {name: name + "/emu", kind: tar.TypeChar}},
		"pipe":                      {simee, {name: name + "/emu", kind: tar.TypeFifo}},
		"the same file twice":       {simee, simee},
		"no simee":                  {{name: name + "/emu", text: "x"}},
		"simee is a directory":      {{name: name + "/simee/", kind: tar.TypeDir}},
		"another version than said": {{name: name + "/simee", text: fakeSimee("1.2.4")}},
		"a simee that fails":        {{name: name + "/simee", text: "#!/bin/sh\nexit 1\n"}},
	} {
		t.Run(what, func(t *testing.T) {
			r := publish(t, "1.2.3", archive(t, entries...))
			dir := t.TempDir()
			_, err := Install(t.Context(), Options{InstallDir: dir, Version: "1.2.3", ReleaseURL: r.URL})
			as[*InstallError](t, err)
			check(t, "installed", tree(t, dir), []string(nil))
			check(t, "written outside", exists(outside), false)
		})
	}
	data := archive(t, simee)
	if err := unpack(t.Context(), bytes.NewReader(data), filepath.Join(t.TempDir(), "new"), name, 10); err == nil {
		t.Error("an archive over the limit was unpacked")
	}
}

func TestAnotherVersionIsReplacedOnlyWhenAsked(t *testing.T) {
	clean(t)
	r := publish(t, "1.2.3", good(t, "1.2.3"))
	dir, elsewhere := t.TempDir(), t.TempDir()
	script(t, dir+"/simee", fakeSimee("1.0.0"))
	script(t, dir+"/emulator/old", "")
	script(t, dir+"/.install-left/simee", "of an install that was killed")
	script(t, elsewhere+"/emu", "not simee's")
	must(t, os.Symlink(elsewhere+"/emu", dir+"/emu"))
	options := Options{InstallDir: dir, Version: "1.2.3", ReleaseURL: r.URL}
	_, err := Install(t.Context(), options)
	check(t, "error", *as[*OtherVersionInstalledError](t, err), OtherVersionInstalledError{Dir: dir, Version: "1.0.0", Wanted: "1.2.3"})
	check(t, "requests", len(r.requests()), 0)

	options.Replace = true
	_, err = Install(t.Context(), options)
	must(t, err)
	check(t, "files", tree(t, dir), []string{"emu", "emulator", "emulator/emu", "simee"})
	kept, err := os.ReadFile(elsewhere + "/emu") // The link was replaced, not written through.
	must(t, err)
	check(t, "what the link led to", string(kept), "not simee's")

	// One that doesn't run is no version.
	script(t, dir+"/simee", "#!/bin/sh\nexit 1\n")
	options.Replace = false
	_, err = Install(t.Context(), options)
	check(t, "version", as[*OtherVersionInstalledError](t, err).Version, "")
	options.Replace = true
	_, err = Install(t.Context(), options)
	must(t, err)
}

func TestAHostWithNoBuildIsNamedWithTheOnesThereAre(t *testing.T) {
	clean(t)
	was := host
	defer func() { host = was }()
	for _, name := range []string{"windows/amd64", "linux/riscv64", "freebsd/arm64"} {
		host = func() (string, string) { goos, goarch, _ := strings.Cut(name, "/"); return goos, goarch }
		dir := t.TempDir()
		_, err := Install(t.Context(), Options{InstallDir: dir})
		if got := as[*UnsupportedHostError](t, err); !strings.HasPrefix(got.Host, name) || !strings.Contains(err.Error(), "darwin/amd64, darwin/arm64, linux/amd64, linux/arm64") {
			t.Errorf("got %v", err)
		}
		check(t, "written", exists(dir+"/.install.lock"), false)
	}
}

// Run by the test below, in processes of its own.
func TestInstallInAnotherProcess(t *testing.T) {
	dir, from, _ := strings.Cut(os.Getenv("SIMEE_GO_TEST_INSTALL"), "|")
	if dir == "" {
		t.Skip("a helper of TestOfTwoProcessesOneInstallsAndTheOtherWaits")
	}
	found, err := Install(t.Context(), Options{InstallDir: dir, Version: "1.2.3", ReleaseURL: from})
	must(t, err)
	check(t, "version", found.Version, "1.2.3")
}

func TestOfTwoProcessesOneInstallsAndTheOtherWaits(t *testing.T) {
	clean(t)
	data := good(t, "1.2.3")
	r := publish(t, "1.2.3", data)
	downloading, release := make(chan struct{}), make(chan struct{})
	r.set("/"+top(t, "1.2.3")+".tar.gz", func(w http.ResponseWriter, _ *http.Request) {
		downloading <- struct{}{}
		<-release
		w.Write(data)
	})
	dir := t.TempDir()
	done := make(chan error, 2)
	start := func() {
		cmd := exec.Command(os.Args[0], "-test.run=^TestInstallInAnotherProcess$", "-test.v")
		cmd.Env = append(os.Environ(), "SIMEE_GO_TEST_INSTALL="+dir+"|"+r.URL)
		go func() {
			out, err := cmd.CombinedOutput()
			if err != nil || !bytes.Contains(out, []byte("--- PASS")) {
				err = fmt.Errorf("%v: %s", err, out)
			}
			done <- err
		}()
	}
	start()
	<-downloading // The first has the lock.
	start()
	time.Sleep(300 * time.Millisecond) // The second comes to it.
	check(t, "in place before it is whole", exists(dir+"/simee"), false)
	// A caller that gives up waiting leaves at once.
	ctx, cancel := context.WithTimeout(t.Context(), 50*time.Millisecond)
	defer cancel()
	_, err := Install(ctx, Options{InstallDir: dir, Version: "1.2.3", ReleaseURL: r.URL})
	check(t, "a canceled wait", errors.Is(err, context.DeadlineExceeded), true)
	close(release)
	must(t, <-done)
	must(t, <-done)
	check(t, "downloads", len(r.requests()), 2)
	check(t, "files", tree(t, dir), []string{"emu", "emulator", "emulator/emu", "simee"})
}

// later is a server that answers once a fakeSimee started it, with its directories.
func later(t *testing.T, directories func() []object) (s *fakeServer, dir string) {
	t.Helper()
	s = serve(t, func(r request) answer {
		if r.Method != "identity" {
			return answer{}
		}
		if directories == nil {
			return answer{result: object{"version": "0.5.1"}}
		}
		return answer{result: object{"version": "9.9.9", "directories": directories()}}
	})
	must(t, os.Rename(s.path, s.path+".later"))
	return s, filepath.Dir(s.path)
}

func TestConnectInstallsOnlyWhenAskedAndWhenItHasToStartAServer(t *testing.T) {
	clean(t)
	r := publish(t, Version, good(t, Version))
	s, _ := later(t, nil)
	install := t.TempDir()
	options := Options{Endpoint: s.path, Start: "simee", InstallDir: install, ReleaseURL: r.URL}
	_, err := Connect(t.Context(), options)
	as[*NotInstalledError](t, err)
	check(t, "written when not asked", tree(t, install), []string(nil))
	check(t, "requests when not asked", len(r.requests()), 0)

	options.Install = true
	for range 2 { // The second client finds the server.
		c, err := Connect(t.Context(), options)
		must(t, err)
		must(t, c.Close())
		options.InstallDir = t.TempDir()
	}
	check(t, "requests", len(r.requests()), 2)
	check(t, "written while a server answers", tree(t, options.InstallDir), []string(nil))

	for _, wrong := range []Options{{Install: true}, {Executable: "/x/simee"}, {Install: true, Start: "/x/simee"}, {Install: true, Start: "simee", Executable: "/x/simee"}} {
		if _, err := Connect(t.Context(), wrong); err == nil || !strings.Contains(err.Error(), "Options.Install") {
			t.Errorf("%+v: got %v", wrong, err)
		}
	}
}

func TestInstallWithNoDirectoryNamedUsesTheSimeeThereIs(t *testing.T) {
	home := clean(t)
	script(t, home+"/path/simee", fakeSimee("1.0.0"))
	t.Setenv("PATH", home+"/path:"+os.Getenv("PATH"))
	r := publish(t, Version, good(t, Version))
	s, _ := later(t, nil)
	c, err := Connect(t.Context(), Options{Endpoint: s.path, Start: "simee", Install: true, ReleaseURL: r.URL})
	must(t, err)
	must(t, c.Close())
	check(t, "requests", len(r.requests()), 0)
}

func TestTheDirectoriesSetAreTheServersAndNoOthersArePassed(t *testing.T) {
	clean(t)
	dir := t.TempDir()
	must(t, os.Mkdir(dir+"/real", 0o755))
	must(t, os.Symlink(dir+"/real", dir+"/link"))
	rows := []object{
		{"name": "state", "path": dir + "/state", "set_by": "SIMEE_STATE_DIR"},
		{"name": "cache", "path": "/c", "set_by": "default"},
		{"name": "downloads", "path": nil, "set_by": "default"},
		// simee resolves a device set's links.
		{"name": "ios_device_set", "path": real(dir + "/real/set"), "set_by": "SIMEE_IOS_DEVICE_SET"},
	}
	s, at := later(t, func() []object { return rows })
	options := Options{Endpoint: s.path, Start: script(t, dir+"/bin/simee", fakeSimee("9.9.9")), StateDir: dir + "/state/", IOSDeviceSet: dir + "/link/set"}
	c, err := Connect(t.Context(), options)
	must(t, err)
	must(t, c.Close())
	ran, err := os.ReadFile(at + "/ran")
	must(t, err)
	check(t, "run", string(ran), "--autostart form-factors\nSIMEE_DOWNLOAD_DIR=\nSIMEE_INSTALL_DIR=\nSIMEE_IOS_DEVICE_SET="+dir+"/link/set\nSIMEE_STATE_DIR="+dir+"/state\n")

	// It runs now: other directories than it has are refused, each by name, and calls too.
	options.CacheDir, options.DownloadDir = "/other", "/d"
	_, err = Connect(t.Context(), options)
	check(t, "error", as[*DirectoriesDifferError](t, err).Directories, []DirectoryDifference{
		{"CacheDir", "/other", "/c", "default"}, {"DownloadDir", "/d", "", "default"}})
	// One it doesn't list.
	_, err = Connect(t.Context(), Options{Endpoint: s.path, RunDir: "/r"})
	check(t, "options", as[*SimeeTooOldError](t, err).Options, []string{"RunDir"})
	// None set: none compared.
	c, err = Connect(t.Context(), Options{Endpoint: s.path})
	must(t, err)
	must(t, c.Close())
}

func TestASimeeFromBeforeTheDirectoriesIsTooOldAndStartsNoServer(t *testing.T) {
	clean(t)
	s, dir := later(t, nil)
	old := script(t, dir+"/old/simee", oldSimee)
	_, err := Connect(t.Context(), Options{Endpoint: s.path, Start: old, CacheDir: "/c", XcodeDir: "/x"})
	got := as[*SimeeTooOldError](t, err)
	check(t, "simee", []string{got.Simee, got.Version}, []string{old, "0.5.1"})
	check(t, "options", got.Options, []string{"CacheDir", "XcodeDir"})
	check(t, "started", exists(s.path), false)

	// Servers that run already: without directories, and without `identity`.
	must(t, os.Rename(s.path+".later", s.path))
	_, err = Connect(t.Context(), Options{Endpoint: s.path, CacheDir: "/c"})
	check(t, "version", as[*SimeeTooOldError](t, err).Version, "0.5.1")
	older := serve(t, func(request) answer {
		return answer{fail: "unknown method `identity`; call `help`", detail: object{"code": "unknown_method"}}
	})
	_, err = Connect(t.Context(), Options{Endpoint: older.path, CacheDir: "/c"})
	as[*SimeeTooOldError](t, err)
}

func TestTheSocketInStateDirIsTheDefaultEndpoint(t *testing.T) {
	clean(t)
	_, err := Connect(t.Context(), Options{StateDir: "/nonexistent/state"})
	check(t, "endpoint", as[*ConnectError](t, err).Endpoint, "/nonexistent/state/simee.sock")
}

// With SIMEE_GO_E2E naming a real simee that has the directory options: started with every directory
// and HOME redirected, it writes nothing anywhere else that it is known to write. It starts no device.
func TestARealSimeeKeepsToTheDirectoriesNamed(t *testing.T) {
	simee := os.Getenv("SIMEE_GO_E2E")
	if simee == "" {
		t.Skip("SIMEE_GO_E2E names no simee")
	}
	usual, err := os.UserHomeDir()
	must(t, err)
	shared := []string{
		usual + "/.simee", usual + "/.local/state/simee", usual + "/Library/Caches/simee",
		usual + "/Library/Application Support/simee", fmt.Sprintf("/tmp/simee-%d", os.Getuid()),
	}
	before := snapshot(shared)
	home := clean(t)
	root, err := os.MkdirTemp("/tmp", "simee-go") // Short enough for sockets.
	must(t, err)
	defer os.RemoveAll(root)
	root = real(root)
	must(t, os.Mkdir(root+"/tmp", 0o700))
	t.Setenv("TMPDIR", root+"/tmp")
	options := Options{
		Start: simee, StateDir: root + "/state", CacheDir: root + "/cache", DownloadDir: root + "/downloads", RunDir: root + "/run",
		AVDDir: root + "/avd", AndroidSDKDir: root + "/sdk", IOSDeviceSet: root + "/set", XcodeDir: root + "/xcode",
	}
	c, err := Connect(t.Context(), options)
	must(t, err)
	defer func() {
		text, err := os.ReadFile(root + "/state/serve/autostart.pid")
		must(t, err)
		pid, err := strconv.Atoi(string(regexp.MustCompile(`\d+`).Find(text)))
		must(t, err)
		must(t, syscall.Kill(pid, syscall.SIGINT))
		for range 100 {
			if syscall.Kill(pid, 0) != nil {
				return
			}
			time.Sleep(50 * time.Millisecond)
		}
		t.Errorf("the server %d didn't stop", pid)
	}()
	defer c.Close()
	var identity json.RawMessage
	must(t, c.Call(t.Context(), "identity", nil, &identity))
	t.Logf("identity: %s", identity)
	must(t, c.Call(t.Context(), "form_factors", nil, nil))
	other := options
	other.CacheDir = root + "/other"
	_, err = Connect(t.Context(), other)
	check(t, "differs", as[*DirectoriesDifferError](t, err).Directories[0].Option, "CacheDir")
	t.Logf("%s, written: %v", runtime.GOOS, tree(t, root))
	check(t, "the home directory", tree(t, home), []string(nil))
	check(t, "TMPDIR", tree(t, root+"/tmp"), []string(nil))
	check(t, "simee's usual directories", snapshot(shared), before)
}

// snapshot is every path in dirs.
func snapshot(dirs []string) (paths []string) {
	for _, dir := range dirs {
		filepath.WalkDir(dir, func(at string, _ fs.DirEntry, err error) error {
			if err == nil {
				paths = append(paths, at)
			}
			return nil
		})
	}
	return paths
}
