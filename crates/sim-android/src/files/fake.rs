//! A stand-in adb for the app-file methods ([`super`]), for tests here and in crates that drive
//! Android devices (feature `testing`). It keeps a device's filesystem in a host directory and
//! runs each command the way the guest would: `run-as <package>` only for a debuggable package,
//! `su 0` and `adb root` only when the image allows them, the shell's own uid kept out of the apps'
//! data dirs, and the rest run by the host's `sh` with the device's paths mapped into that
//! directory. `stat` (toybox's `-c` and `-L`), `chown`, `restorecon`, `chmod`, `cat`, `mv`,
//! `mkdir`, `id` and `realpath` are stand-ins too: `stat` answers every file's owner and mode from
//! [`FakeFiles::set_owner`] (a symlink's own mode is 777, as Linux has it), except a temp dir's
//! (`.simee-write-*`), which is the uid's that made it (`id -u`: 0 as root, the app's through
//! `run-as`) with the mode the umask gave; `mv` is toybox's,
//! with `-T` unless [`FakeFiles::old_toybox`] (API 29's has none); the rest pass through to the
//! host's tools, and are where the hostile app's moves ([`FakeFiles::late_swap_temp_files`] and
//! the like) happen. As a real device's `adb exec-in`, the fake's carries back no exit status.
//!
//! The hostile app owns its data dir, so it can rename, remove and plant any entry in it, but
//! not touch what is inside a directory root made there with mode 0700: the fake leaves alone
//! whatever is inside a `.simee-write-*` dir root made, never one the app made in its place
//! ([`FakeFiles::swap_in_own_temp_dir`]). The host's shell runs every script as one uid, so its
//! `[ -O ]` is always true; `stat` is what tells whose a temp dir is.
//!
//! The device has two third-party apps: `com.example.app`, debuggable, with `files/notes.txt`
//! (`hello`), `shared_prefs/a.xml`, `cache/c.bin`, a `lib` dir (as the system leaves one) and
//! `files/out`, a symlink to a directory outside the container holding `secret.txt`; and
//! `com.example.release`, a release build with `files/r.txt` (`release`) and, for user 10,
//! `data/user/10/com.example.release/files/r10.txt`. Each has an APK
//! (`data/app/~~<x>==/<package>-<y>==/base.apk`), `data/data` links to `data/user/0`, and
//! `com.example.app` has `sdcard/Android/data/com.example.app/files/ext.txt`.

use std::path::{Path, PathBuf};

use crate::Android;
use crate::testing::write_script;

/// What root the fake device's image offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    /// None: a production image (`adb root` is refused, there is no `su`).
    None,
    /// adbd already runs as root.
    Adbd,
    /// `su 0` works (a userdebug image whose adbd isn't root).
    Su,
    /// `adb root` restarts adbd as root; until then it isn't.
    AdbRoot,
}

impl Root {
    fn name(self) -> &'static str {
        match self {
            Root::None => "none",
            Root::Adbd => "adbd",
            Root::Su => "su",
            Root::AdbRoot => "adb-root",
        }
    }
}

/// A [`fake_files_adb`]: its log, the device's filesystem, and the directory outside it.
pub struct FakeFiles {
    tools: PathBuf,
    /// The device's `/`.
    pub device: PathBuf,
    /// A directory outside every container (`files/out` in `com.example.app` links to it).
    pub outside: PathBuf,
}

/// Installs the fake as `android`'s adb (the SDK's `platform-tools/adb`), its device seeded as
/// the module docs say, with `root`.
pub fn fake_files_adb(android: &Android, root: Root) -> FakeFiles {
    let tools = android.env.sdk_root.as_ref().expect("sdk root").join("platform-tools");
    let device = tools.join("device");
    let outside = tools.join("outside");
    let _ = std::fs::remove_dir_all(&device);
    let file = |rel: &str, bytes: &[u8]| {
        let path = device.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, bytes).expect("seed");
    };
    file("data/user/0/com.example.app/files/notes.txt", b"hello");
    file("data/user/0/com.example.app/shared_prefs/a.xml", b"<map />");
    file("data/user/0/com.example.app/cache/c.bin", &[0, 1, 2]);
    file("data/user/0/com.example.app/lib/.keep", b"");
    file("data/user/0/com.example.release/files/r.txt", b"release");
    file("data/user/10/com.example.release/files/r10.txt", b"user 10");
    file("sdcard/Android/data/com.example.app/files/ext.txt", b"external");
    file("data/app/~~Ab==/com.example.app-Cd==/base.apk", b"PK\x03\x04app");
    file("data/app/~~Ef==/com.example.release-Gh==/base.apk", b"PK\x03\x04release");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(outside.join("secret.txt"), b"secret").expect("secret");
    std::os::unix::fs::symlink("user/0", device.join("data/data")).expect("data/data");
    std::os::unix::fs::symlink(&outside, device.join("data/user/0/com.example.app/files/out")).expect("out");
    std::fs::write(tools.join("debuggable"), "com.example.app\n").expect("debuggable");
    std::fs::write(tools.join("owner"), "10123:10123:660\n").expect("owner");
    let _ = std::fs::remove_file(tools.join("rooted"));
    for state in [
        "adb.log",
        "chown.log",
        "restorecon.log",
        "attack",
        "attack-late",
        "attack-mv",
        "attack-dir",
        "made",
        "attack-target",
        "swap-after-guard",
        "old-toybox",
        "upload-fails",
        "pty-stdin",
        "late-exec-in",
        "corrupt-upload",
        "no-sha256sum",
        "chown-fails",
        "install-as",
        "test-only",
        "settings.system",
        "settings.secure",
        "settings.global",
    ] {
        let _ = std::fs::remove_file(tools.join(state));
    }
    std::fs::write(tools.join("root"), root.name()).expect("root");
    let bin = tools.join("fakebin");
    std::fs::create_dir_all(&bin).expect("fakebin");
    write_script(&bin.join("stat"), FAKE_STAT);
    write_script(&bin.join("chown"), FAKE_CHOWN);
    write_script(&bin.join("restorecon"), FAKE_RESTORECON);
    write_script(&bin.join("chmod"), FAKE_CHMOD);
    write_script(&bin.join("tar"), FAKE_TAR);
    write_script(&bin.join("cat"), FAKE_CAT);
    write_script(&bin.join("sha256sum"), FAKE_SHA256SUM);
    write_script(&bin.join("mv"), FAKE_MV);
    write_script(&bin.join("realpath"), FAKE_REALPATH);
    write_script(&bin.join("mkdir"), FAKE_MKDIR);
    write_script(&bin.join("id"), FAKE_ID);
    write_script(&bin.join("pidof"), FAKE_PIDOF);
    write_script(&bin.join("settings"), FAKE_SETTINGS);
    write_script(&tools.join("adb"), FAKE_ADB);
    FakeFiles { tools, device, outside }
}

impl FakeFiles {
    /// The reverses the device holds, `<serial> tcp:<device> tcp:<host>` per line.
    pub fn reverses(&self) -> Vec<String> {
        std::fs::read_to_string(self.tools.join("reverses")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// Sets the device's `namespace` settings table to `rows` (`key=value` lines), as `settings
    /// list` prints it; `put` and `delete` change it.
    pub fn set_settings(&self, namespace: &str, rows: &str) {
        std::fs::write(self.tools.join(format!("settings.{namespace}")), rows).expect("settings");
    }

    /// The device's `namespace` settings table as `settings list` prints it now.
    pub fn settings_rows(&self, namespace: &str) -> String {
        std::fs::read_to_string(self.tools.join(format!("settings.{namespace}"))).unwrap_or_default()
    }

    /// Each invocation's arguments, in order, without the leading `-s <serial>`.
    pub fn calls(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.tools.join("adb.log")).unwrap_or_default();
        text.lines().map(|l| l.strip_prefix("-s ").and_then(|r| r.split_once(' ')).map_or(l, |(_, r)| r).to_owned()).collect()
    }

    /// Makes `adb install` and `install-multiple` install as `package` (the fake reads no APK).
    pub fn install_as(&self, package: &str) {
        std::fs::write(self.tools.join("install-as"), package).expect("install-as");
    }

    /// Makes the fake's installs refuse with `INSTALL_FAILED_TEST_ONLY` unless given `-t`.
    pub fn test_only(&self) {
        std::fs::write(self.tools.join("test-only"), "").expect("test-only");
    }

    /// Makes `package` debuggable, so `run-as` reaches it.
    pub fn debuggable(&self, package: &str) {
        let path = self.tools.join("debuggable");
        let mut text = std::fs::read_to_string(&path).unwrap_or_default();
        text.push_str(&format!("{package}\n"));
        std::fs::write(path, text).expect("debuggable");
    }

    /// The `uid:gid:mode` `stat` answers for every file.
    pub fn set_owner(&self, owner: &str) {
        std::fs::write(self.tools.join("owner"), format!("{owner}\n")).expect("owner");
    }

    /// Where the device's `path` is on the host.
    pub fn on_device(&self, path: &str) -> PathBuf {
        self.device.join(path.trim_start_matches('/'))
    }

    /// Each `chown` as `<uid:gid> <path>`: the path it changed (a symlink's target, unless `-h`),
    /// relative to the device's `/` with symlinks resolved (`data/user/0`, not `data/data`).
    pub fn chowns(&self) -> Vec<String> {
        self.changed("chown.log")
    }

    /// Each path `restorecon` relabeled, as [`FakeFiles::chowns`] has them.
    pub fn restorecons(&self) -> Vec<String> {
        self.changed("restorecon.log")
    }

    fn changed(&self, log: &str) -> Vec<String> {
        let device = format!("{}/", std::fs::canonicalize(&self.device).expect("device").display());
        let text = std::fs::read_to_string(self.tools.join(log)).unwrap_or_default();
        text.lines().map(|l| l.replace(&device, "")).collect()
    }

    /// From now on a hostile app swaps what each write leaves for its finish as soon as
    /// `exec-in` has written it: a temp file in its dir for a symlink to `outside/victim`, a temp
    /// dir for a symlink to `outside` (the dir itself moved aside, to `<name>.moved`).
    pub fn swap_temp_files(&self) {
        std::fs::write(self.tools.join("attack"), "swap").expect("attack");
    }

    /// From now on a hostile app swaps a temp file in its dir for a symlink to `outside/victim`
    /// after every check, just before `chmod` sets its mode.
    pub fn late_swap_temp_files(&self) {
        std::fs::write(self.tools.join("attack-late"), "swap").expect("attack-late");
    }

    /// From now on, as soon as a write's upload makes its temp dir, a hostile app moves it aside
    /// (to `<name>.moved`) and makes a dir of its own, mode 0700, under the same name: a real
    /// dir, not a symlink, so only its owner tells it from root's.
    pub fn swap_in_own_temp_dir(&self) {
        std::fs::write(self.tools.join("attack-dir"), "swap").expect("attack-dir");
    }

    /// The next time `mv` moves a temp file over its target, a hostile app first replaces the
    /// target with a symlink to the `outside` dir.
    pub fn swap_target_in_mv(&self) {
        std::fs::write(self.tools.join("attack-mv"), "swap").expect("attack-mv");
    }

    /// The next `exec-in` is followed by a hostile app replacing `path` (the device's) with a
    /// symlink to the `outside` dir: after the write's checks, before its finish.
    pub fn swap_for_outside_link_after_upload(&self, path: &str) {
        std::fs::write(self.tools.join("attack-target"), path.trim_start_matches('/')).expect("attack-target");
    }

    /// The next time a `verb` (`shell`, `exec-out`) command's guard resolves `checked` (the
    /// device's path), a hostile app then moves `dir` aside and puts a symlink to `outside` in
    /// its place: after the guard, before what follows it.
    pub fn swap_after_guard(&self, verb: &str, checked: &str, dir: &str) {
        let line = format!("{verb}|{}|{}\n", checked.trim_start_matches('/'), dir.trim_start_matches('/'));
        std::fs::write(self.tools.join("swap-after-guard"), line).expect("swap-after-guard");
    }

    /// From now on `mv` is API 29's toybox's, which has no `-T`.
    pub fn old_toybox(&self) {
        std::fs::write(self.tools.join("old-toybox"), "").expect("old-toybox");
    }

    /// From now on what `exec-in` runs fails to write (`cat`: no space left on device).
    pub fn fail_upload(&self) {
        std::fs::write(self.tools.join("upload-fails"), "").expect("upload-fails");
    }

    /// From now on `exec-in` is API 36's: its command's stdin is a pty the host closes after the
    /// last byte, so `cat` reads EIO there (exit 1) and the shell gets SIGHUP.
    pub fn pty_stdin(&self) {
        std::fs::write(self.tools.join("pty-stdin"), "").expect("pty-stdin");
    }

    /// From now on `exec-in` returns as soon as adb has its bytes and the device's shell runs the
    /// command a second later, as a slow `run-as` start does: the temp dir isn't there yet when
    /// the next call looks for it.
    pub fn late_exec_in(&self) {
        std::fs::write(self.tools.join("late-exec-in"), "").expect("late-exec-in");
    }

    /// From now on what `exec-in` runs turns every `\r` into `\n` as it writes, as a cooked tty's
    /// ICRNL would: the same length, other bytes.
    pub fn corrupt_upload(&self) {
        std::fs::write(self.tools.join("corrupt-upload"), "").expect("corrupt-upload");
    }

    /// From now on the device has no `sha256sum`, as an old toybox.
    pub fn no_sha256sum(&self) {
        std::fs::write(self.tools.join("no-sha256sum"), "").expect("no-sha256sum");
    }

    /// From now on `chown` fails.
    pub fn fail_chown(&self) {
        std::fs::write(self.tools.join("chown-fails"), "").expect("chown-fails");
    }

    /// Whether `adb root` restarted adbd as root.
    pub fn rooted(&self) -> bool {
        Path::new(&self.tools.join("rooted")).exists()
    }
}

const FAKE_STAT: &str = r#"L=; [ "$1" = -L ] && { L=1; shift; }
[ "$1" = -c ] || { echo "fake stat: -c only" >&2; exit 2; }
fmt=$2; shift 2; rc=0
IFS=: read -r ou og om < "$(dirname "$0")/../owner"
for f in "$@"; do
  u=$ou g=$og m=$om
  if [ -L "$f" ] && [ -z "$L" ]; then t="symbolic link"; s=$(readlink "$f" | tr -d '\n' | wc -c | tr -d ' '); m=777
  elif [ -d "$f" ]; then t=directory; s=4096
    made=$(awk -F'|' -v p="$(cd "$f" && pwd -P)" '$1 == p { v = $2 } END { print v }' "$(dirname "$0")/../made" 2>/dev/null)
    [ -n "$made" ] && { u=${made%%:*}; m=${made##*:}; g=${made#*:}; g=${g%%:*}; }
  elif [ -e "$f" ]; then t="regular file"; s=$(wc -c < "$f" | tr -d ' ')
  else echo "stat: '$f': No such file or directory" >&2; rc=1; continue; fi
  printf '%s\n' "$fmt" | sed -e "s|%F|$t|g" -e "s|%s|$s|g" -e "s|%u|$u|g" -e "s|%g|$g|g" -e "s|%a|$m|g" -e "s|%n|$f|g"
done
exit $rc
"#;

/// The host's `chmod`, after the hostile app's late swap ([`FakeFiles::late_swap_temp_files`]).
/// The guest's toybox `tar`: an archive of nothing but end blocks is "Not tar" to it (#4523).
const FAKE_TAR: &str = r#"#!/bin/sh
case "$1" in
  -x*)
    f=${2:-}
    if [ -f "$f" ] && [ -z "$(PATH=${PATH#*fakebin:} command tr -d '\0' < "$f" | PATH=${PATH#*fakebin:} command head -c 1)" ]; then
      echo "tar: Not tar" >&2; exit 1
    fi;;
esac
PATH=${PATH#*fakebin:} exec tar "$@"
"#;

const FAKE_CHMOD: &str = r#"here=$(cd "$(dirname "$0")/.." && pwd)
if [ -e "$here/attack-late" ]; then
  for f in "$@"; do
    case "$(basename "$f")" in .simee-write-*) ;; *) continue;; esac
    d=$(cd "$(dirname "$f")" && pwd -P)
    case "$(awk -F'|' -v p="$d" '$1 == p { v = $2 } END { print v }' "$here/made" 2>/dev/null)" in ""|10123:*) ;; *) continue;; esac
    rm -f "$f"; ln -s "$here/outside/victim" "$f"
  done
fi
PATH=${PATH#*fakebin:} exec chmod "$@"
"#;

/// The host's `mkdir`, keeping whose each temp dir is (`made`: `<path>|<uid>:<gid>:<mode>`, the
/// last line for a path wins), and the hostile app's swap of one ([`FakeFiles::swap_in_own_temp_dir`]).
const FAKE_MKDIR: &str = r#"here=$(cd "$(dirname "$0")/.." && pwd)
PATH=${PATH#*fakebin:} command mkdir "$@" || exit $?
mode=$(printf '%o' $((0777 & ~0$(umask))))
for d in "$@"; do
  case "$(basename "$d")" in .simee-write-*) ;; *) continue;; esac
  p=$(cd "$d" && pwd -P)
  echo "$p|$SIMEE_FAKE_UID:$SIMEE_FAKE_UID:$mode" >> "$here/made"
  if [ "$SIMEE_FAKE_VERB" = exec-in ] && [ -e "$here/attack-dir" ]; then
    PATH=${PATH#*fakebin:} command mv "$p" "$p.moved"
    echo "$p.moved|$SIMEE_FAKE_UID:$SIMEE_FAKE_UID:$mode" >> "$here/made"
    PATH=${PATH#*fakebin:} command mkdir -m 700 "$p"
    echo "$p|10123:10123:700" >> "$here/made"
  fi
done
"#;

/// `id -u`: the uid the device runs the script as.
const FAKE_ID: &str = r#"[ "$*" = -u ] && { echo "$SIMEE_FAKE_UID"; exit 0; }
PATH=${PATH#*fakebin:} exec id "$@"
"#;

/// The host's `cat`, failing to write in what `exec-in` runs after [`FakeFiles::fail_upload`].
/// toybox's `pidof`: no app has a process here, so it exits 1 as toybox's does (macOS has no
/// `pidof` at all, which reads as an error, not as "not running").
/// `settings list|put|delete <namespace>` over `settings.<namespace>` beside the adb script (one
/// `key=value` row per line); a namespace with no file is refused as the guest refuses a bad one.
const FAKE_SETTINGS: &str = r#"t=$(dirname "$0")/..
[ "$1" = --user ] && shift 2
f="$t/settings.$2"
[ -f "$f" ] || { echo "Invalid namespace '$2'"; exit 255; }
case "$1" in
list) cat "$f";;
put) awk -F= -v k="$3" '$1 != k' "$f" > "$f.new"; echo "$3=$4" >> "$f.new"; mv "$f.new" "$f";;
delete) awk -F= -v k="$3" '$1 != k' "$f" > "$f.new"; mv "$f.new" "$f";;
*) echo "Invalid command: $1"; exit 255;;
esac
"#;

const FAKE_PIDOF: &str = "exit 1\n";

/// toybox's `sha256sum`, or none at all after [`FakeFiles::no_sha256sum`] (an old toybox).
const FAKE_SHA256SUM: &str = r#"here=$(cd "$(dirname "$0")/.." && pwd)
[ -e "$here/no-sha256sum" ] && { echo "sh: sha256sum: not found" >&2; exit 127; }
PATH=${PATH#*fakebin:}
if command -v sha256sum > /dev/null; then exec sha256sum "$@"; fi
exec shasum -a 256 "$@"
"#;

const FAKE_CAT: &str = r#"here=$(cd "$(dirname "$0")/.." && pwd)
real() { PATH=${PATH#*fakebin:} command cat "$@"; }
[ "$SIMEE_FAKE_VERB" = exec-in ] || exec env PATH="${PATH#*fakebin:}" cat "$@"
rc=0
if [ -e "$here/upload-fails" ]; then
  echo "cat: xwrite: No space left on device" >&2; rc=1
elif [ -e "$here/corrupt-upload" ]; then
  real "$@" | tr '\r' '\n' || rc=1
else
  real "$@" || rc=1
fi
# On a pty stdin (API 36's exec-in) the shell gets SIGHUP once the host closes it, and a cat that
# read everything then reads EIO.
if [ -e "$here/pty-stdin" ]; then
  [ "$rc" = 0 ] && echo "cat: -: I/O error" >&2
  kill -HUP "$PPID"; exit 1
fi
exit "$rc"
"#;

/// toybox's `mv SOURCE DEST`: without `-T` a DEST that is a directory, or a symlink to one,
/// takes SOURCE in; with it, rename(2): a symlink at DEST is replaced, never followed. API 29's
/// toybox has no `-T` ([`FakeFiles::old_toybox`]).
const FAKE_MV: &str = r#"here=$(cd "$(dirname "$0")/.." && pwd)
real() { PATH=${PATH#*fakebin:} command mv "$@"; }
t=
while :; do
  case "$1" in
  -*) case "$1" in *T*) [ -e "$here/old-toybox" ] && { echo "mv: Unknown option 'T'" >&2; exit 1; }; t=1;; esac; shift;;
  *) break;;
  esac
done
src=$1; dst=$2
case "$(basename "$src")" in .simee-write-*)
  if [ -e "$here/attack-mv" ]; then rm -f "$here/attack-mv"; rm -rf "$dst"; ln -s "$here/outside" "$dst"; fi;;
esac
if [ -n "$t" ]; then
  if [ -d "$dst" ] && [ ! -L "$dst" ]; then echo "mv: '$dst': Is a directory" >&2; exit 1; fi
  [ -L "$dst" ] && rm -f "$dst"
fi
real -f "$src" "$dst"
"#;

/// The host's `realpath`, after which the hostile app may swap a dir ([`FakeFiles::swap_after_guard`]).
const FAKE_REALPATH: &str = r#"here=$(cd "$(dirname "$0")/.." && pwd)
out=$(PATH=${PATH#*fakebin:} realpath "$@") || exit $?
printf '%s\n' "$out"
if [ -f "$here/swap-after-guard" ]; then
  IFS='|' read -r verb checked dir < "$here/swap-after-guard"
  if [ "$verb" = "$SIMEE_FAKE_VERB" ] && [ "$out" = "$(PATH=${PATH#*fakebin:} realpath "$here/device/$checked")" ]; then
    rm -f "$here/swap-after-guard"
    PATH=${PATH#*fakebin:} mv "$here/device/$dir" "$here/device/$dir.orig"
    ln -s "$here/outside" "$here/device/$dir"
  fi
fi
"#;

/// Logs what it changes to `chown.log`: with `-h` the link itself, otherwise what it points at.
const FAKE_CHOWN: &str = r#"here=$(dirname "$0")/..
h=; rec=
while :; do case "$1" in -h) h=1; shift;; -R) rec=1; shift;; *) break;; esac; done
[ -e "$here/chown-fails" ] && { echo "chown: Operation not permitted" >&2; exit 1; }
ids=$1; shift; rc=0
resolve() { if [ -d "$1" ] && [ ! -L "$1" ]; then (cd "$1" && pwd -P); else echo "$(cd "$(dirname "$1")" && pwd -P)/$(basename "$1")"; fi; }
for f in "$@"; do
  { [ -e "$f" ] || [ -L "$f" ]; } || { echo "chown: $f: No such file or directory" >&2; rc=1; continue; }
  if [ -n "$rec" ]; then
    find "$f" | while read -r p; do echo "$ids $(resolve "$p")" >> "$here/chown.log"; done
    continue
  fi
  if [ -n "$h" ]; then r="$(cd "$(dirname "$f")" && pwd -P)/$(basename "$f")"; else r=$(realpath "$f"); fi
  echo "$ids $r" >> "$here/chown.log"
done
exit $rc
"#;

/// Logs what it relabels to `restorecon.log`, never following a symlink (toybox's doesn't).
const FAKE_RESTORECON: &str = r#"here=$(dirname "$0")/..
rc=0; rec=
while :; do case "$1" in -R|-r) rec=1; shift;; -*) shift;; *) break;; esac; done
resolve() { if [ -d "$1" ] && [ ! -L "$1" ]; then (cd "$1" && pwd -P); else echo "$(cd "$(dirname "$1")" && pwd -P)/$(basename "$1")"; fi; }
for f in "$@"; do
  { [ -e "$f" ] || [ -L "$f" ]; } || { echo "restorecon: $f: No such file or directory" >&2; rc=1; continue; }
  if [ -n "$rec" ]; then
    find "$f" | while read -r p; do echo "$(resolve "$p")" >> "$here/restorecon.log"; done
    continue
  fi
  echo "$(cd "$(dirname "$f")" && pwd -P)/$(basename "$f")" >> "$here/restorecon.log"
done
exit $rc
"#;

const FAKE_ADB: &str = r#"here=$(dirname "$0")
printf '%s\n' "$*" >> "$here/adb.log"
serial=
[ "$1" = "-s" ] && serial=$2 && shift 2
dev="$here/device"
mode=$(cat "$here/root")
rooted() { [ "$mode" = adbd ] || [ -e "$here/rooted" ]; }
if rooted; then uid=0; else uid=2000; fi
case "$1" in
root)
  if rooted; then echo "adbd is already running as root"; exit 0; fi
  if [ "$mode" = adb-root ]; then touch "$here/rooted"; echo "restarting adbd as root"; exit 0; fi
  echo "adbd cannot run as root in production builds"; exit 1;;
wait-for-device) exit 0;;
reverse)
  # `reverse <remote> <local>`, `reverse --remove <remote>` and `reverse --list` on `reverses`,
  # `<serial> <remote> <local>` per line, as the stock fake in `testing` keeps them.
  shift
  f="$here/reverses"; touch "$f"
  case "$1" in
    --list) grep "^$serial " "$f" | while read -r _ a b; do echo "UsbFfs $a $b"; done;;
    --remove)
      grep -q "^$serial $2 " "$f" || { echo "adb: error: listener '$2' not found" >&2; exit 1; }
      grep -v "^$serial $2 " "$f" > "$f.$$"; mv "$f.$$" "$f";;
    *) grep -v "^$serial $1 " "$f" > "$f.$$"; echo "$serial $1 $2" >> "$f.$$"; mv "$f.$$" "$f";;
  esac
  exit 0;;
install|install-multiple)
  # Installs as the package named by `install-as`: the files (every one given) under a new APK dir.
  pkg=$(cat "$here/install-as" 2>/dev/null)
  [ -n "$pkg" ] || { echo "fake adb: no package to install as" >&2; exit 2; }
  shift; first=; t=
  for a in "$@"; do case "$a" in -t) t=1;; -*) ;; *) [ -n "$first" ] || first=$a;; esac; done
  if [ -f "$here/test-only" ] && [ -z "$t" ]; then
    echo "adb: failed to install $first: Failure [INSTALL_FAILED_TEST_ONLY: Failed to install test-only apk. Did you forget to add -t?]"; exit 1
  fi
  [ -f "$first" ] || { echo "Failure [INSTALL_FAILED_INVALID_APK]"; exit 1; }
  d="$dev/data/app/~~New==/$pkg-New=="; mkdir -p "$d" "$dev/data/user/0/$pkg"
  for a in "$@"; do case "$a" in -*) ;; *) cp "$a" "$d/$(basename "$a")";; esac; done
  echo "Performing Streamed Install"; echo Success; exit 0;;
shell|exec-out|exec-in) verb=$1;;
*) echo "fake adb: unhandled: $*" >&2; exit 2;;
esac
shift
cmd="$*"
case "$cmd" in
"id -u") if rooted; then echo 0; else echo 2000; fi; exit 0;;
"pm list packages -3 -f")
  for apk in "$dev"/data/app/*/*/base.apk; do
    d=${apk#"$dev"}; p=${d%/base.apk}; p=${p##*/}; p=${p%-*}
    echo "package:$d=$p"
  done
  exit 0;;
"pm path "*)
  pkg=${cmd#pm path }; found=
  for apk in "$dev"/data/app/*/"$pkg"-*/*.apk; do [ -f "$apk" ] || continue; found=1; echo "package:${apk#"$dev"}"; done
  [ -n "$found" ] || exit 1
  exit 0;;
"getprop ro.build.version.sdk") echo 34; exit 0;;
"getprop ro.product.cpu.abi") echo arm64-v8a; exit 0;;
"getprop ro.build.fingerprint") echo "google/sdk_gphone64_arm64/emu64a:14/UE1A/1:userdebug/dev-keys"; exit 0;;
"dumpsys package "*) printf '    versionCode=7 minSdk=21 targetSdk=34\n    versionName=1.2.3\n'; exit 0;;
"am force-stop "*) exit 0;;
"pm clear "*)
  # pm clear [--user <n>] <package>: user 0 when no --user is given, as pm's.
  pkg=${cmd#pm clear }; user=0
  case "$pkg" in "--user "*) pkg=${pkg#--user }; user=${pkg%% *}; pkg=${pkg#"$user" };; esac
  if [ -d "$dev/data/user/$user/$pkg" ]; then
    find "$dev/data/user/$user/$pkg" -mindepth 1 -maxdepth 1 ! -name lib -exec rm -rf {} +
    echo Success
  else
    echo Failed
  fi
  exit 0;;
"run-as "*)
  rest=${cmd#run-as }; pkg=${rest%% *}; cmd=${rest#"$pkg" }
  [ -d "$dev/data/user/0/$pkg" ] || { echo "run-as: unknown package: $pkg" >&2; exit 1; }
  grep -qx "$pkg" "$here/debuggable" || { echo "run-as: package not debuggable: $pkg" >&2; exit 1; }
  [ "$cmd" = "id -u" ] && { echo 10123; exit 0; }
  uid=10123;;
"su 0 "*)
  [ "$mode" = su ] || { echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; }
  cmd=${cmd#su 0 }
  [ "$cmd" = "id -u" ] && { echo 0; exit 0; }
  uid=0;;
*)
  if ! rooted; then
    case "$cmd" in *"/data/user/"*|*"/data/data/"*) echo "/system/bin/sh: Permission denied" >&2; exit 1;; esac
  fi;;
esac
# Every device path the client sends is quoted: map those (and only those, not the `/data/` in
# `/sdcard/Android/data/`) into the device's directory.
cmd=$(printf '%s' "$cmd" | sed -e "s#'/data/#'$dev/data/#g" -e "s#'/sdcard/#'$dev/sdcard/#g" -e "s#'/storage/emulated/0/#'$dev/sdcard/#g")
export SIMEE_FAKE_VERB="$verb" SIMEE_FAKE_UID="$uid"
if [ "$verb" = exec-in ]; then
  # adb exec-in carries back neither the command's output nor its exit status.
  if [ -e "$here/late-exec-in" ]; then
    cat > "$here/late-in"
    ( sleep 1; PATH="$here/fakebin:$PATH" sh -c "$cmd" < "$here/late-in" > /dev/null 2>&1 ) > /dev/null 2>&1 &
    exit 0
  fi
  PATH="$here/fakebin:$PATH" sh -c "$cmd" > /dev/null 2>&1
  if [ -e "$here/attack" ]; then
    find "$dev" -name '.simee-write-*' ! -type l ! -name '*.moved' ! -path '*/.simee-write-*/*' | while read -r t; do
      if [ -d "$t" ]; then mv "$t" "$t.moved"; ln -s "$here/outside" "$t"; else rm -f "$t"; ln -s "$here/outside/victim" "$t"; fi
    done
  fi
  if [ -f "$here/attack-target" ]; then
    t="$dev/$(cat "$here/attack-target")"; rm -f "$here/attack-target"; rm -rf "$t"; ln -s "$here/outside" "$t"
  fi
  exit 0
fi
PATH="$here/fakebin:$PATH" exec sh -c "$cmd"
"#;
