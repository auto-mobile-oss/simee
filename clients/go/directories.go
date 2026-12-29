package simee

import (
	"context"
	"encoding/json"
	"errors"
	"path/filepath"
	"runtime"
)

// directory is one directory option: its name, simee's flag and variable for it, and its row in
// `identity.directories`.
type directory struct {
	option, flag, variable, row string
	path                        string
	macOnly                     bool // Only a Mac's `identity` lists it.
}

// directories are the ones the caller set, absolute. simee has the defaults; none is copied here.
func (o Options) directories() ([]directory, error) {
	var set []directory
	for _, d := range []directory{
		{"StateDir", "--state-dir", "SIMEE_STATE_DIR", "state", o.StateDir, false},
		{"CacheDir", "--cache-dir", "SIMEE_CACHE_DIR", "cache", o.CacheDir, false},
		{"DownloadDir", "--download-dir", "SIMEE_DOWNLOAD_DIR", "downloads", o.DownloadDir, false},
		{"RunDir", "--run-dir", "SIMEE_RUN_DIR", "run", o.RunDir, false},
		{"AVDDir", "--avd-dir", "SIMEE_AVD_DIR", "avd", o.AVDDir, false},
		{"AndroidSDKDir", "--android-sdk-dir", "SIMEE_ANDROID_SDK_DIR", "android_sdk", o.AndroidSDKDir, false},
		{"IOSDeviceSet", "--ios-device-set", "SIMEE_IOS_DEVICE_SET", "ios_device_set", o.IOSDeviceSet, true},
		{"XcodeDir", "--xcode-dir", "SIMEE_XCODE_DIR", "xcode", o.XcodeDir, true},
	} {
		if d.path == "" {
			continue
		}
		var err error
		if d.path, err = filepath.Abs(d.path); err != nil {
			return nil, err
		}
		set = append(set, d)
	}
	return set, nil
}

func names(set []directory) (names []string) {
	for _, d := range set {
		names = append(names, d.option)
	}
	return names
}

// takesDirectories asks simee whether it has the flags of the directories set. The version can't
// tell: v0.5.1 has none of them, and builds after it say 0.5.1 until the next release.
func takesDirectories(ctx context.Context, simee Found, set []directory) error {
	if len(set) == 0 {
		return nil
	}
	var args []string
	for _, d := range set {
		args = append(args, d.flag, d.path)
	}
	if _, err := versionOf(ctx, simee.Path, args...); ctx.Err() != nil {
		return ctx.Err()
	} else if err != nil {
		return &SimeeTooOldError{Simee: simee.Path, Version: simee.Version, Options: names(set), Err: err}
	}
	return nil
}

// checkDirectories compares the directories set with those of the server just connected to.
func (l *link) checkDirectories(ctx context.Context) error {
	if len(l.directories) == 0 {
		return nil
	}
	reply, _, err := l.send(ctx, "identity", map[string]any{}, false)
	if err != nil {
		return err
	}
	tooOld := &SimeeTooOldError{Simee: "the server at " + l.options.Endpoint, Options: names(l.directories)}
	if !*reply.OK {
		if failed := apiError(reply.Error, reply.ErrorDetail); failed.Code != "unknown_method" {
			return failed
		}
		tooOld.Err = errors.New("it has no `identity`")
		return tooOld
	}
	type row struct {
		Name  string
		Path  *string
		SetBy string `json:"set_by"`
	}
	var identity struct {
		Version     string
		Directories []row
	}
	if err := json.Unmarshal(reply.Result, &identity); err != nil {
		return &ProtocolError{"`identity` answered another type: " + err.Error()}
	}
	tooOld.Version = identity.Version
	rows := map[string]row{}
	for _, r := range identity.Directories {
		rows[r.Name] = r
	}
	differ := &DirectoriesDifferError{Endpoint: l.options.Endpoint}
	for _, d := range l.directories {
		if d.macOnly && runtime.GOOS != "darwin" {
			continue
		}
		theirs, listed := rows[d.row]
		if !listed {
			tooOld.Err = errors.New("its `identity` doesn't list the directory of " + d.option)
			return tooOld
		}
		has := ""
		if theirs.Path != nil {
			has = *theirs.Path
		}
		if has == "" || filepath.Clean(has) != d.path && real(has) != real(d.path) {
			differ.Directories = append(differ.Directories, DirectoryDifference{d.option, d.path, has, theirs.SetBy})
		}
	}
	if len(differ.Directories) > 0 {
		return differ
	}
	if !l.tableChecked {
		l.tableChecked = true
		l.compareTable(reply.Result)
	}
	return nil
}

// real is an absolute path with the symlinks of the part that exists resolved.
func real(dir string) string {
	if end, err := filepath.EvalSymlinks(dir); err == nil {
		return end
	}
	parent := filepath.Dir(dir)
	if parent == dir {
		return dir
	}
	return filepath.Join(real(parent), filepath.Base(dir))
}
